# Narsor documentation

Start with the [project README](../README.md) for what Narsor is and how to
install it.

## User guides (`docs/user/`)

- [Command-line interface](user/cli.md) — `narsor-cli`, global options, exit codes.
- [Terminal interface](user/tui.md) — the `narsor` TUI.
- [Browser interface](user/web.md) — the same in a web browser (`narsor-web`).
- [Workflows](user/workflows.md) — YAML contract in brief, built-in workflows.
- [Running AI agents](user/agents.md) — `AgentAction`, sessions, permissions.
- [The conductor](user/conductor.md) — the per-execution assistant.
- [Remote tasks and backends](user/remote.md) — the control plane from the user's side.
- [Automations and queues](user/observers.md) — catalogue scripts that create tasks from Jira and serve decision gates of PR/MR reviews (entry, check and exit scripts).
- [Configuration](user/configuration.md) — the config file and the on-disk layout.
- [Local tasks in Docker](user/local-docker.md) — the Docker work mode of the local backend: task image, tokens, limits.

## Operations (`docs/operations/`)

- [Linux installation and server operation](operations/installation.md)
- [Remote execution backends](operations/remote-backends.md)
- [Administering Narsor on Kubernetes](operations/administration.md) — `narsor-admin`: one instance per user, fleet upgrades.
- [Quick start: Narsor on a Rancher project](operations/rancher-quickstart.md)
- [The gateway and sleeping instances](operations/gateway.md)
- [OIDC login](operations/oidc-login.md) — `narsor-cli auth login` with any OIDC provider.
- [Updates](operations/updates.md) — update order for changes of the protocol or the stored data.

## Development (`docs/dev/`)

- [Building and testing](dev/building-and-testing.md) — also known limitations.
- [Architecture decisions](dev/architecture.md)
- [Components](dev/components.md) — the crates, the binaries and their dependencies.
- [Runner report contract](dev/runner-report-contract.md) — what a runner sends to the control plane, and what it gets back.
- [Domain model](dev/domain-model.md)
- [Workflow schema](dev/workflow-schema.md)
- [CONTRIBUTING.md](../CONTRIBUTING.md)

## Working artifacts

`docs/brainstorms/`, `docs/plans/`, `docs/solutions/`, `docs/code-reviews/`,
`docs/follow-ups/`, `docs/residual-review-findings/` and `docs/sources/` are
working artifacts of the development process. Most are written in Polish and
are kept as history; they are not maintained as user documentation.
