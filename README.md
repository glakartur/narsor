<p align="center">
  <img src="docs/assets/narsor-logo.svg" alt="Narsor" width="232">
</p>

# Narsor

**Narsor is a software factory built on AI agents and a flexibly defined
workflow.** It is not just a workflow processor: the goal is to turn an idea
or a task into delivered software by orchestrating agents (Claude Code, Codex,
OpenCode, GitHub Copilot) and people along a process you define yourself.

The process is described in YAML — a graph of states, actions, decisions and
transitions — so the same factory can be shaped to different teams, projects
and ways of working: from a single agent fixing a bug to a multi-stage line
with analysis, implementation, review and human approval. Agents do the work,
people stay in control where it matters, and every run is traceable and
recoverable (state and events are persisted, so runs can be resumed and
audited).

## Features

### What makes Narsor different

- **The conductor: an AI supervisor for each task** — every task has its own
  assistant that watches the run and acts on its own when it is sure. It
  chooses the output of an agent step that gave no usable answer, restarts a
  failed step when that is safe, decides `decision` steps marked
  `by: conductor`, and answers questions of agents (`autopilot: on` or
  `best-effort`). When it is not sure, it gives the decision to a person,
  with its analysis and a proposal. Each decision is recorded with its
  confidence and rationale. You can also talk to it about the task in a chat.
- **Model and effort chosen per step** — a step asks for a model tier
  (`small` … `max`) and an effort (`low` … `max`); each harness maps the tier
  to its own model. A `profile` step lets an agent decide how strong a model
  the next steps need, and repeated failures of a step raise its tier and
  effort up to a `ceiling`. Simple steps stay cheap, and hard steps get a
  stronger model.
- **Multi-repository tasks** — one workflow works on several repositories.
  Each step says which repositories it may change, which it may only read,
  and where it starts. You choose the repositories and branches when you
  create the task.
- **Automations and queues** — shell scripts in the catalogue connect Narsor
  to Jira, GitHub, GitLab or any other source. They create tasks from new
  items (for example, new Jira issues), and they move a waiting workflow on
  when something happens outside (for example, when the reviewer of a merge
  request is done).
- **Deploy it the way you work** — the same workflows and the same
  catalogue run in every setup, and you change the setup with configuration,
  not with code:
  - **local** — everything on your machine, each task as a local process;
  - **local with Docker** — each task in its own container, built from the
    base image and component scripts you choose;
  - **network server** — a control plane on a dedicated VM behind your
    HTTPS proxy, used from your own computers;
  - **Kubernetes with a local frontend** — an administrator gives each user
    an instance in its own namespace with one command; the TUI, CLI or
    browser interface stays on your machine and logs in with OIDC (any
    provider: Entra ID, CAS, Auth0 …); task runners start as Pods only when
    a task needs them, and an idle instance sleeps and wakes on demand, so
    it costs nothing while nobody uses it.
- **Cost under control** — tokens and cost are counted for each step and
  each task, and the subscription limits of Claude Code and GitHub Copilot
  are shown in the interface.

### Also included

- **Four agent harnesses** — Claude Code, Codex, OpenCode and GitHub
  Copilot. A workflow can name one per step, or use the installation's
  default.
- **YAML workflows** — agent, script, human and decision steps connected by
  labeled transitions, validated before they run.
- **People in the loop** — a workflow stops for an approval or a decision,
  an agent can ask a question, and you can write to the agent of a waiting
  or failed step.
- **Full history** — the state and every event of a task are persisted, so a
  task can be resumed after a restart and audited later.
- **CLI, TUI and browser interface** — `narsor-cli` for scripts, `narsor`
  in the terminal, `narsor-web` in a browser.

## Install

On x86_64 Linux (glibc), with `git` on `PATH`:

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh | bash
```

The installer asks for a role: **local** (everything on your computer),
**frontend** (the TUI, CLI and browser interface for a remote server),
**server** or **admin**. For workflows with agent steps, install an agent
harness (for example `claude`, `codex` or `opencode`) as well.

To choose between a local setup, a network server and a multi-user
Kubernetes platform, see [Install Narsor](docs/install/README.md). To build
from source, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Quick start

```bash
narsor-cli validate tests/fixtures/cli/greet.yaml   # check a definition
mkdir -p ~/.narsor/catalog/workflows                # your catalogue folder (client.catalog)
cp tests/fixtures/cli/greet.yaml ~/.narsor/catalog/workflows/
narsor-cli catalog approve                          # the server uses only what you approve
narsor-cli run greet \
    --input "greeting=Good morning" \
    --input "script_path=$PWD/tests/fixtures/cli/announce.sh"
narsor-cli list                                     # then: narsor-cli show <EXECUTION_ID>
narsor                                              # or open the full-screen interface
```

The example files are in this repository; after an approval, `narsor-cli run
template --input example_text="Hello"` runs the built-in workflow. An example
catalogue of automations and queues (a review label on pull and merge
requests, new Jira issues as tasks) is in [`examples/catalog/`](examples/catalog/);
see [automations and queues](docs/user/automations.md).

## Documentation

The full index is in [`docs/README.md`](docs/README.md).

- **Install** — [choose a setup](docs/install/README.md),
  [Linux](docs/install/linux.md), [network server](docs/install/server.md),
  [Kubernetes](docs/install/kubernetes.md).
- **Use** — [connect to a server](docs/user/connecting.md),
  [CLI](docs/user/cli.md), [TUI](docs/user/tui.md),
  [browser interface](docs/user/web.md), [workflows](docs/user/workflows.md),
  [AI agents](docs/user/agents.md), [conductor](docs/user/conductor.md),
  [tasks](docs/user/tasks.md), [automations and queues](docs/user/automations.md),
  [configuration](docs/user/configuration.md), [catalogue](docs/user/catalogue.md).
- **Operate** — [control plane](docs/operations/server.md),
  [`narsor-admin`](docs/operations/narsor-admin.md),
  [cluster contract](docs/operations/cluster-contract.md),
  [gateway and sleep](docs/operations/gateway.md),
  [OIDC login](docs/operations/oidc-login.md),
  [updates](docs/operations/updates.md).
- **Develop** — [CONTRIBUTING.md](CONTRIBUTING.md),
  [building and testing](docs/dev/building-and-testing.md),
  [architecture decisions](docs/dev/architecture.md),
  [domain model](docs/dev/domain-model.md),
  [workflow schema](docs/dev/workflow-schema.md).

## License

See [`LICENSE`](LICENSE).
