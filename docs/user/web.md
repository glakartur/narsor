# Browser interface

The browser interface does what the [TUI](tui.md) does, in a web browser:
the task queue, the details of a task, answers to what waits for you, the
actions of a task, new tasks, history, repositories, the approval of the
catalogue, the default harness and the task limit.

It is served by **`narsor-web`**, a separate program. `narsor-web` serves
the files of the interface and passes the owner API (`/control/v1`) on to a
`narsor-server`, the same API the TUI and the CLI use. `narsor-server`
itself serves no interface. The files are compiled into the `narsor-web`
binary; nothing else is installed and the build needs no Node toolchain.

## Setups

| Setup | `narsor-web` runs | `web.upstream` | `web.token` |
|---|---|---|---|
| Everything on your computer | on your computer | `local` (default): the local daemon, discovered or launched like the CLI and TUI do. When `web.upstream` is not set and `client.server` is (see [Save the server](connecting.md#save-the-server)), `narsor-web` uses `client.server` | `server` (default) |
| Your computer in front of a remote server | on your computer | `https://narsor.example.com` | `server`, with the server's token from `NARSOR_TOKEN_FILE`, `NARSOR_TOKEN_COMMAND` or `NARSOR_TOKEN` |
| Everything on the remote side | next to the server, behind a TLS proxy | the server's address | `passthrough`: every browser presents its own token |

```bash
narsor-web --open          # the default setup: the local daemon, browser opened
NARSOR_WEB__UPSTREAM=https://narsor.example.com \
NARSOR_TOKEN_COMMAND='my-oidc-token' narsor-web --open
```

The settings are the `web` section of the shared
[configuration](configuration.md) (`web.bind`, `web.upstream`, `web.token`,
`web.image_check`);
`narsor-cli config show` lists them.
`narsor-web` accepts `--root` and `--config` like the other programs.

`web.bind` must be a loopback address (default `127.0.0.1:8484`).
`narsor-web` does not serve TLS yet, and a browser treats plain HTTP as a
secure context only on loopback. To reach the interface from other machines,
put a TLS proxy in front of a loopback `narsor-web`. A server in network mode
then lists the address of `narsor-web` in `server.tls.trusted_proxies`; `narsor-web`
passes the proxy's `X-Forwarded-Proto` on in the `passthrough` mode.

## Tokens

- **`server` mode:** `narsor-web` holds the server's token (the local
  daemon's from its discovery file `{state}/run/daemon.json`, or a remote server's from the token
  sources above, read again after a `401`). The browser gets a **session
  token** of `narsor-web`, new at each start: `narsor-web --open` puts it in
  the address, and it is in the file `{state}/narsor-web/web-session` (mode `0600`;
  `{state}` is the state root, `server.state`). The server's token never reaches the browser. If the
  local daemon restarts on another port with another token, `narsor-web`
  finds it again by itself.
- **`passthrough` mode:** the browser presents the server's own token (an
  OIDC access token of the installation owner; there is no OIDC sign-in in
  the browser yet). When it expires, the interface returns to the sign-in
  form.

The sign-in form says which token it needs (*Where to get a token*).

### Claim the instance

Before it opens, the interface asks the server who the token is. For an
instance without an owner it shows a **claim code** field; when the token
does not own the instance, the sign-in form shows the reason. The cases are
the same as for `auth login` (see
[Sign in and claim](connecting.md#sign-in-and-claim)).

In the `server` mode the claim binds the identity of the token that
`narsor-web` sends to the server: the person who started `narsor-web`, not
the person at the browser. In the `passthrough` mode it binds the identity
of the browser's own token.

### Security

- In the `server` mode anyone who reaches `narsor-web` acts as the owner of
  the server. Therefore: loopback only; every API call must carry the
  session token (compared in constant time); a request whose `Host` is not
  `127.0.0.1`, `localhost` or `[::1]` with the right port, or whose
  `Origin` is another site, is refused with `403` (other sites and DNS
  rebinding).
- Only the routes the interface uses go through (`/control/v1/…`,
  `/settings/…`, `/auth/v1/whoami`, `POST /auth/v1/claim`, `/tasks`);
  anything else is a
  `404`, so `narsor-web` is no open relay. A request that changes something
  below `/control/v1/` passes only for `tasks`, `concurrency-limit` and
  `workflows`. The routes that change the catalogue on the server are a `404`
  in both modes: use the [Catalogue page](#the-catalogue-page).
- The routes of the approval (`/gateway/v1/catalog…`) run git and scripts on
  the computer of `narsor-web`. They need the session token, also to read, and
  they do not exist in the `passthrough` mode.
- `--open` never puts the session token in a process argument: the browser
  opener gets a page in its own state directory
  (`{state}/narsor-web/web-open.html`, mode `0600`)
  that sends the browser on to `/ui/#token=…`. A browser never sends the
  fragment to a server; the interface moves the token to the session storage
  of the tab and removes it from the address bar at once.
- The pages go out with a strict content security policy (scripts, styles
  and connections only from the same origin, no inline code, no framing),
  without a referrer and with `nosniff`. Text from agents, runners and
  workflows is always shown as text, never as HTML.

## The screen

The interface has six views. Each view is a page with its own address:

| View | Address |
|---|---|
| *Tasks* | `#/tasks`, or `#/task/<id>/<tab>` with a task selected |
| *History* | `#/history`, or `#/history/<id>` with an archived task selected |
| *Automations* | `#/automations`, or `#/automations/<queue>` with a queue open |
| *Repositories* | `#/repositories` |
| *Catalogue* | `#/catalogue` |
| *Task egress* | `#/task-egress` |

A new view is a new entry in the browser history, so the browser's back and
forward buttons switch the views, and a reload comes back to the same place.
Each view keeps its last selection while another one is shown. The old
address `#/catalog-sets` opens *Catalogue*, and `#/queues…` opens
*Automations*; an address the
interface does not know opens *Tasks*.

- **Header:** connection state (`live`, `retrying (Ns)`, `no connection`,
  with the age of the data when not live), the name of the view shown, the
  default harness, the slots, the counters `?` (tasks that ask) and `!`
  (tasks with a problem) and the usage limits of the harnesses. When the
  catalogue waits for you, a label says why and opens the
  [Catalogue page](#the-catalogue-page). The view name
  (`Tasks ▾`) is a button: it drops down a menu with the six views, a
  separator, then *Harness*, *Limit* and *Help*. There is no *Quit*: close
  the browser tab. In the menu `↓` / `↑` / `Home` / `End` move, `Enter`
  chooses, and `Esc` or a click outside closes it.
- **Task list:** the queue in server order, with the same state icons as the
  TUI, a text filter, *hide ✓* (hide finished tasks) and *next ?* (the
  next task that waits for you). ▲ ▼ (or `+` / `-`) move a queued task.
- **Details:** the workspaces, the status row, the usage row, and six tabs —
  *Conversation* (the agent conversation, tool calls folded, subagents grouped;
  a prompt header names its author, see
  [Running AI agents](agents.md#agentaction--running-an-ai-agent); *raw* on an
  entry shows its fields and the raw line, see
  [The task details](tui.md#the-task-details)),
  *Progress* (the steps; a chosen step shows its conversation), *Events*
  (the workflow events), *Conductor* (the conductor: chat, proposals,
  decisions), *State* (the execution state) and *Info*.
- **State:** every value the workflow sees now, as one sorted list of
  `path: value` rows: the context (`context:variables:NAME`,
  `context:artifacts:NAME:location`, …), the local values of each step
  (`locals:STEP:NAME`) and the conductor's state (`conductor:…`). A string
  shows as its text; other values show as JSON. The tab reads the state when
  you open it and when you press *Refresh*, never in the background, and
  shows the time of the read. A value with more than one line, or one that
  does not fit the width, is folded to its first line (`›`); a click, or
  `Enter` / `Space` on the row, unfolds it (`⌄`) and folds it again.
  Unfolded rows stay unfolded after *Refresh*. When the state cannot be read
  (an archived task, a task that has not started), the tab says why. The same
  list prints with `narsor-cli task state TASK_ID` (`--json` for the state
  unflattened).
- **Conductor — chat threads:** a selector above the chat chooses the
  conversation with the conductor: *+ new chat* first, then *main chat*
  (the main thread), then the other threads by title with the time of their
  last message (the most recently used first). The chat shows the chosen thread and a
  message goes to it. With *+ new chat*, the first message starts a new
  thread and gives it its title; the selector then chooses the new thread.
  The selector starts at the main thread when you open a task. A runner
  older than threads lists none: then the tab has no selector and shows the
  main chat, as before threads. The same threads are in `narsor-cli task
  conductor threads|chat --thread|history --thread`.
- **Waiting for you:** the forms the server offers for the task. Choose an
  entry, fill its fields, send. What you type stays when the list refreshes
  and when you look at another task; the browser asks before it closes a tab
  with text that was not sent.
- **Actions:** what you can do with the task now, as the server offers it
  (pause, resume, select a step, archive …). Irreversible actions say so and
  ask for confirmation. Archive is offered when the run reached a terminal
  state of its workflow or the task never started; move a stuck task to a
  terminal state first (see [Archive](tasks.md#archive)). The comment
  you type for a selected `agent` or `profile` step goes to the end of the
  prompt of the first agent attempt of that step, under "Operator recovery
  note:", and does not stay for later runs.
- **Actions — Clone:** every task, active or archived, offers *Clone*. It
  opens the new-task dialog filled from the task: ticket, title, workflow,
  inputs and the repositories of the workspaces you choose. Change any field
  before you create the task. The new task uses the workflow version that is
  in the catalogue now; when it differs from the version of the source task,
  the form says so. Inputs the workflow no longer declares, repositories that
  are no longer registered, and the profile, harness and resources
  are not copied; the form names what it left out. When the workflow is no
  longer in the catalogue, *Clone* is refused with the reason. The new task
  shares no storage, conversation or history with the source.
- **History** (a page): the archived tasks, as a table on the left and the
  details of the selected task on the right. The table has one row per task
  with ticket, name, workflow, outcome, start, end, duration and cost. Start
  is when the task was created; end is when its run ended (for a task with no
  known end, when it was archived). The cost cell shows the total; the full
  split shows on hover and in the details. `—` means that nothing reported a
  cost. The outcome is the status the workflow gives the terminal state the
  task reached (*completed*, *failed*, *cancelled*), or *stopped*, *error* or
  *in &lt;state&gt;* for a task archived without reaching one; tasks archived
  before the server recorded outcomes show *unknown*. A task archived by force
  (`narsor-cli task archive --force`) shows ` (forced)` after the outcome. One search field
  filters by ticket, name and workflow; a click on a column header sorts by
  it, a second click reverses the order. The default order is by end, the
  most recently ended first. The details show the header (title, ticket,
  workflow and version, workspaces, the full cost line), a summary (outcome,
  total duration, the time spent waiting for a person against agent and
  script work, and how many steps ran more than once), the step timeline (each
  step on a shared time axis with its duration, status and share of the cost),
  *Info*, *Copy link* and *Clone*. The conversation, the events and the
  conductor chat were deleted with the storage when the task was archived. A
  link to a task that is not in the archive opens the History with no
  selection and a notice.

- **Automations** (a page, read-only): the queues of the
  catalogue with their entries and the catalogue files that cannot be used,
  and in a queue its automations (scripts, state, last run, errors) and the
  tasks that wait on it. The page has no forms: to change a queue or an
  automation, change its file in the catalogue. A task with a queue entry
  has one mark on its row. See
  [Automations and queues](automations.md#9-queue-views).
- **New task:** a note says when your catalogue folder has changes without an
  approval: the task uses the approved catalogue. In the `passthrough` mode
  there is no note, and the branch of a repository of a catalog set has no
  list: type it.
- **Repositories** (a page): the repositories of the approved catalogue.
  *Add* and *Remove* change only your catalogue folder. The instance uses the
  change after an approval on the *Catalogue* page. Without a folder on the
  computer of `narsor-web` they are not offered.
- **A gate that watches a queue:** while a `human` gate waits or its task is
  stopped, *Actions* offers *Start again*, which closes the wait and asks again in a new
  episode (the queue's `out` scripts run first, then its `in` scripts; an
  older runner refuses it, and the refusal is shown). When an entry script
  of the queue failed after its last retry, the gate step shows the status
  `failure` on *Progress*, and each attempt of an entry or exit script is
  an event of the step there. You can still answer the gate. See
  [Automations and queues](automations.md#4-entry-and-exit-scripts).

Below 900 px of width the list (or the History table) and the details are
shown one at a time; the `←` button in the details goes back to the list
(`Esc` does not). The address follows the selection (`#/task/<id>/<tab>`,
`#/history/<id>`), so a reload comes back to the same place.

Changes are blocked while the connection is not live, as in the TUI.

### The Task egress page

The page does what [`narsor-cli egress`](cli.md#egress) does: it shows
whether the egress filter is on and whether it is required, and the button
*Turn on* or *Turn off* (disabled while the platform administrator requires
the filter). Below are your own entries (*Remove…* asks first), the field
*New entry* with *Add*, the read-only entries of the catalog sets with their
set prefix, and the table of blocked attempts. The *Info* tab of a task
lists the blocked attempts of that task. On a local controller the page says
that the filter applies only to tasks on Kubernetes. See
[Task egress](kubernetes.md#task-egress).

### The Catalogue page

The page does what [`narsor-cli catalog`](cli.md#catalog) does: it compares
your catalogue folder with the approved catalogue of the instance, and
approves changes. It has the panes *Sets*, *Details* and *Actions* of the
[TUI](tui.md#the-catalogue): the same rows and marks, the same details, and
the same limit of *Actions* to one source with **Approve** *set* and
**Check** *set* **for new versions**. Only the way you use them differs:

| In the TUI | On the page |
| --- | --- |
| `↓` / `↑` in *Sets* | A click on a row selects it. |
| `Enter` in *Sets* | `Enter` on a row, or **Only** *set*, limits *Actions* to that source. |
| `Esc` in *Actions* | `Esc` or **All actions** shows every action again. |
| *Details* shows an approval while *Actions* has the focus | *Details* shows the step, the output and the result of an approval that runs or has a report, until you click a row. |

*Actions* shows the first of these situations that applies:

| Situation | What the page offers |
| --- | --- |
| The instance has another address than before | Both addresses, and **Accept the new address**. Until then no check runs and nothing else is read. |
| An approved version was built and not sent | **Send** (exactly the approved version), **Discard** or **Later**. When another version is active by now, only a discard is possible, and the page says why. |
| No catalogue in the folder | **Create an example**, or **Download the approved catalogue** |
| This folder and another computer changed the same item | The three texts of each file. Edit your file, then **Use my version**. |
| Another computer approved a newer version | **Merge** (see [Two computers](cli.md#two-computers)) |
| Changes | The differences and **Approve…** |

```mermaid
flowchart LR
    page["differences,<br/>complete scripts"] --> ask["one question"]
    ask -- "Approve" --> job["narsor-web builds<br/>and sends"]
    job --> active["the new version<br/>is active"]
    class page ext
    class ask,job narsor
    class active focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Control | What it does |
| --- | --- |
| The box at your folder, at a set or at new versions | Leaves that part out. The page compares again before you can approve. |
| **Approve…**, then **Approve** | Approves exactly what the page shows, and gives the [consents](cli.md#consent) that the approval needs. When the content changes in between, the question closes and nothing starts. |
| **Agree** | Gives one consent that only a check needs. |
| **Skip these versions** | Hides these new versions of tools and base images until others come. |
| **Check for new versions** | Fetches the [catalog sets](catalogue.md#catalog-sets) with your own git access and looks for new versions of tools and base images. |
| **Approve** *set*, **Check** *set* **for new versions** | Only with a limit to one source (above). |
| **Restore the previous version…** | Shows what changes, then activates the previous version again. Offered only when there is one. |
| **Cancel** | Stops a running approval, until the version is being sent. |

The card **Local files of set components** lists the slots of the set
components (see
[Local files of a set component](catalogue.md#local-files-of-a-set-component)).

The approval runs in `narsor-web`, not in the page. It goes on when you
reload or close the tab, and a new page shows it with the end of its output.
When `narsor-web` ends, it stops the approval and its build first.

`narsor-web` also checks in the background, at most once per
`client.image.check_interval`. That check never asks and runs nothing without
your consent. No check of `narsor-web` can ask for a password, a passphrase
or a new host key: when git needs one, run `narsor-cli catalog check` in a
terminal.

| `web.token` | `web.image_check` | The page | Check in the background |
| --- | --- | --- | --- |
| `server` | `true` (default) | complete | yes |
| `server` | `false` | complete | no |
| `passthrough` | any | *Sets* and *Details* of the approved catalogue (each set with its repository, ref and commit), read only, without *Actions* | no |

In the `passthrough` mode the page has no *Actions* pane. It says that an
approval runs in `narsor-web` or the TUI on the computer that has the
catalogue folder.

### The set editor

The *Sets* pane has the buttons **New set** and **Edit set**. **Edit set** is
disabled, with the reason, for `local` and for a set that is no longer in
`catalog-sets.yaml`. In the `passthrough` mode the page has neither button.
The editor replaces the panes and has three parts: *Repository and set file*
(**Read the set file**, then **Agree** for the first-fetch consent), *Linked
files* and *Secrets*. A secret shows `has a value` or `no value`. The masked
field and **Send** send a value to the instance; the page does not keep it.
**Save** writes the set, **Cancel** closes the editor and writes nothing.
**Save** is not available while the rows come from an earlier read.

The parts, the rules and the refusals are in
[Add or change a set with the set editor](catalogue.md#add-or-change-a-set-with-the-set-editor).
After the save, *Actions* is limited to the set and offers **Check** and
**Approve**.

## Keyboard

Shortcuts do nothing while the focus is in a text field. `?` shows them.
The views, the default harness and the task limit have no keys: use the menu
under the view name in the header (or the browser's back and forward). There
are no `Alt+digit` shortcuts. As in the TUI, one action has one key, and
movement is the arrows only.

| Key | Action |
|---|---|
| `↓` / `↑` | next / previous task (*Tasks*, *History*) |
| `Space` | next task that waits for you (*Tasks*) |
| `/` | filter (*Tasks*), search (*History*) |
| `z` | hide finished tasks (*Tasks*) |
| `Enter` | open the details (narrow screen, *Tasks*, *History*); limit *Actions* to the set in a row (*Catalogue*) |
| `[` / `]` | previous / next tab (*Tasks*) |
| `Home` / `End` | start / end of the conversation (*Conversation*, *Progress*) |
| `.` | actions of the task (*Tasks*) |
| `Shift+N` | new task (*Tasks*) |
| `+` / `-` | move a queued task up (it runs earlier) / down (*Tasks*) |
| `u` | refresh now |
| `?` | the list of shortcuts |
| `Esc` | close a dialog or the view menu (only that); show every action again (*Catalogue*, after a limit) |
| `Ctrl+Enter` | send a message (in a message field) |

## Differences from the TUI

- `u` refreshes the list.
- The views are pages with addresses, and the menu under the view name has
  no *Quit*; `Esc` does not open it, and there are no `Alt+digit` keys.
- A new task that is being sent is shown in the new-task dialog
  (*sending…*, *not sent* with *Retry*), not as a row of the list.
- *History* is a sortable, searchable table with a details panel (summary, step timeline, *Info*), not a list with the details pane with tabs.
- No drag and drop in the queue; use ▲ ▼ or `+` / `-`.
- No OIDC sign-in in the browser (paste a token).
