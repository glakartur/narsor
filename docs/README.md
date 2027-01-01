# Narsor documentation

Start with the [project README](../README.md) for what Narsor is. Then
follow the part that matches what you want to do.

| I want to… | Read |
| --- | --- |
| try Narsor on my computer | [Install on Linux](install/linux.md), then the [quick start](../README.md#quick-start) |
| choose how to deploy Narsor | [Install Narsor: choose a setup](install/README.md) |
| connect to an instance I was given | [Connect to a server](user/connecting.md) |
| update the image my tasks or automation scripts run in | [The runtime images](user/task-image.md) |
| write or run a workflow | [Workflows](user/workflows.md), [Running AI agents](user/agents.md) |
| give each developer an instance on Kubernetes | [Install on Kubernetes](install/kubernetes.md) |
| give a user their instance | [Hand the instance over](install/kubernetes.md#10-hand-the-instance-over) |
| work on Narsor itself | [CONTRIBUTING.md](../CONTRIBUTING.md), [Building and testing](dev/building-and-testing.md) |

## Install (`docs/install/`)

Only installation: each guide ends when Narsor runs and you can connect.

- [Choose a setup](install/README.md) — the setups, their requirements, how
  the parts fit, known limitations.
- [Install on Linux](install/linux.md) — the release installer: roles
  `local`, `frontend`, `server`, `admin`; unattended install; uninstall.
- [Install a network server](install/server.md) — a control plane on a VM
  behind a corporate proxy; its own local controller runs the tasks on the VM.
- [Install on Kubernetes](install/kubernetes.md) — a multi-user platform,
  step by step, for plain Kubernetes and for a Rancher project with Kyverno.

## Use Narsor (`docs/user/`)

Getting started:

- [Connect to a server](user/connecting.md) — sign in, claim, tokens, a
  sleeping instance.
- [Command-line interface](user/cli.md) — `narsor-cli`: options, commands,
  exit codes.
- [Terminal interface](user/tui.md) — the `narsor` TUI.
- [Browser interface](user/web.md) — the same in a web browser (`narsor-web`).

Running work:

- [Workflows](user/workflows.md) — the YAML contract in brief, built-in
  workflows.
- [Running AI agents](user/agents.md) — `AgentAction`, sessions, permissions.
- [The conductor](user/conductor.md) — the per-task assistant.
- [Tasks](user/tasks.md) — lifecycle, queue and slots, usage-limit waits,
  materials.
- [Automations and queues](user/automations.md) — catalogue scripts that
  create tasks from Jira and answer the decision gates of PR/MR reviews.

Configuring:

- [Configuration](user/configuration.md) — the configuration file and the
  on-disk layout.
- [The catalogue](user/catalogue.md) — profiles, runtimes, secrets,
  shared catalog sets from git; what the server and the controller read.
- [The runtime images](user/task-image.md) — the images of the tasks and of
  the automation scripts: when an approval builds them and where they go.
- [Local tasks in Docker](user/local-docker.md) — the Docker work mode: the
  runtime definitions, tokens, limits.
- [Your instance on Kubernetes](user/kubernetes.md) — what you configure in
  your own namespace, the Claude Code profile.

## Operate (`docs/operations/`)

Reference for the people who run Narsor for others.

- [The control plane](operations/server.md) — trusted and network mode,
  the owner (claim code, owner value), one controller per server, controller identities, an external local
  controller.
- [The observer worker](operations/observer-worker.md) — runs the scripts of
  automations: settings, secrets, isolation.
- [Login configuration](operations/oidc-login.md) — the OIDC client for
  `narsor-cli auth login`.
- [Updates](operations/updates.md) — what to do for updates that change the
  protocol or the stored data.

Kubernetes:

- [`narsor-admin` reference](operations/narsor-admin.md) — `admin.yaml`, add
  (with a claim code or `--owner`), doctor, list, remove, upgrade.
- [Cluster contract](operations/cluster-contract.md) — what the cluster must
  deliver, and how `doctor` checks it.
- [The task egress filter](operations/task-egress.md) — the filter in every
  task Pod on Kubernetes: the allowlist, required mode, blocked attempts,
  resources.
- [The gateway and sleeping instances](operations/gateway.md) — routing,
  sleep and wake, values.
- [The instance chart](operations/instance-chart.md) — chart values, objects,
  manual install, upgrade and enrollment.
- [Container images](operations/container-images.md) — release images,
  mirroring, building, the task image contract.
- [Example site profiles](../deploy/site-profiles/README.md).

## Develop (`docs/dev/`)

- [Building and testing](dev/building-and-testing.md) — also tests against a
  real cluster and known limitations.
- [Architecture decisions](dev/architecture.md)
- [Components](dev/components.md) — the crates, the binaries and the runtime
  processes.
- [Runner report contract](dev/runner-report-contract.md) — what a runner
  sends to the control plane, and what it gets back.
- [Domain model](dev/domain-model.md)
- [Workflow schema](dev/workflow-schema.md)
- [Conductor chat: security notes](dev/conductor-chat-security.md)
- [Writing documentation](dev/writing-docs.md) — how to write the
  documentation for administrators and users.
- [CONTRIBUTING.md](../CONTRIBUTING.md)

## Working artifacts

`docs/brainstorms/`, `docs/plans/`, `docs/solutions/`, `docs/code-reviews/`,
`docs/follow-ups/`, `docs/residual-review-findings/` and `docs/sources/` are
working artifacts of the development process. Most are written in Polish and
are kept as history; they are not maintained as user documentation.
