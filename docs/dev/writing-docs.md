# Writing documentation

Rules for everyone who writes or changes the documentation for the
administrators and the users of Narsor: people and AI agents. This
documentation is `README.md`, `docs/README.md` and the pages under
`docs/install/`, `docs/user/` and `docs/operations/`.

## One topic, one place

Each topic has exactly one page (or one section) that describes it. Other
pages give a short sentence and a link. Do not copy a description into a
second page: two copies drift apart.

Before you write, find where the topic lives:

```bash
grep -rn "<flag, setting, command or message>" README.md docs/README.md docs/install docs/user docs/operations
```

- The topic has a place: change it there, and link to it.
- The topic has no place: add a section to the page of the audience (see
  below). Add a new page only when the topic does not fit any page.

## Where it goes

```mermaid
flowchart LR
    q{"Who reads it?"}
    q -- "installs Narsor<br/>(steps, once)" --> install["docs/install/"]
    q -- "uses Narsor<br/>(CLI, TUI, web, workflows)" --> user["docs/user/"]
    q -- "runs Narsor for others<br/>(settings, reference)" --> ops["docs/operations/"]
    class q focal
    class install,user,ops narsor
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
```

| Folder | Contains | Does not contain |
| --- | --- | --- |
| `docs/install/` | Steps in order, until Narsor runs and you can connect. | Reference of every option: link to `operations/`. |
| `docs/user/` | What a user does and sees: commands, screens, messages. | Server internals and operator settings. |
| `docs/operations/` | Reference for the operator: settings, chart values, the model behind a feature, updates. | Step-by-step installation. |

The model of a feature (what it means, its modes, its limits) belongs to
`operations/`. A user page shows only what the user does and sees, and
links to the model.

## When behavior changes

A change of a command, flag, setting, message or flow makes old text
wrong. Before you report the change as done:

1. Search the documentation for every old command, flag,
   setting and message (`grep`, above), and update or remove each hit.
2. Update the reference tables: settings in
   [Configuration](../user/configuration.md), chart values in
   [The instance chart](../operations/instance-chart.md), CLI options in
   [Command-line interface](../user/cli.md).
3. A change of the protocol or of stored data needs a section in
   [Updates](../operations/updates.md): the update order and the rollback.
4. Describe the current state only. No "now", "new" or "no longer"
   outside `updates.md`.

## Show, do not tell

Use the form that the reader understands fastest:

| Content | Form |
| --- | --- |
| A flow, a decision, the parts and how they connect | Mermaid diagram |
| Options, settings, states, modes, messages and what to do | Table |
| Commands and their output | Code block (`bash`, `console`, `yaml`) |
| Why something is so, a warning | 1-3 sentences of prose |

A diagram does not replace the text that a reader needs to act. Keep both
short. Mermaid diagrams use the shared palette:

```text
classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827   %% Narsor parts and steps
classDef focal fill:#fde68a,stroke:#ea580c,color:#111827    %% the subject or the result
classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827      %% outside parts, other cases
```

## Write short and exact

- English. Short sentences, one instruction in each. Active voice, present
  tense: "`add` prints the URL", not "the URL will be printed".
- Address the reader as "you". Use the words of the screen and the code.
- Copy commands, flags, settings and messages exactly from the code, in
  backticks. Check them against the source, not against the plan.
- No filler, no history of the change, no repetition of the page above.
- Show one example, not all variants. Put the variants in a table.
- A page that grows past the screen it needs is a sign to cut or to link.

## Links and the index

- Use relative links with anchors: `[The owner](../operations/server.md#the-owner)`.
  An anchor is the heading in lower case, punctuation removed, spaces as `-`.
- A new page gets a line in [docs/README.md](../README.md) and a link from
  at least one related page. A page that nothing links to is not found.
- A renamed heading breaks its anchor: search for the old anchor and fix
  every link.
- Check before you finish:

  ```bash
  cargo test --test integration docs_links
  ```

## Checklist

- [ ] The topic is described in one place; other pages link to it.
- [ ] Every old command, flag, setting and message is updated.
- [ ] Reference tables and `updates.md` are updated when they apply.
- [ ] Flows are diagrams, options and messages are tables.
- [ ] A new page is in `docs/README.md` and linked from a related page.
- [ ] `docs_links` passes.
