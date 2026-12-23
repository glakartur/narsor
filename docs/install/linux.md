# Install on Linux

The release installer installs the prebuilt Narsor binaries and writes a
first configuration. Use it for a computer that runs everything (`local`),
for the computer of a person who connects to a remote server (`frontend`),
for a network server (`server`, see [Install a network server](server.md)),
and for the computer of a Kubernetes platform administrator (`admin`).

The installer needs `curl` or `wget`, `sha256sum` and an x86_64 Linux host.
It does not need Rust or the GitHub CLI. The release target is
`x86_64-unknown-linux-gnu`, built on Ubuntu 22.04, so the host needs a
compatible glibc; a musl-only system such as Alpine is not supported. To
build from source, see [CONTRIBUTING.md](../../CONTRIBUTING.md).

## 1. Run the installer

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh | bash
```

The `/releases/latest/download/` URL always points to the newest published
release. The `install.sh` attached to a release installs that release when it
runs without a version; only the copy in the repository defaults to `latest`.
To install another version, pass its tag:

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh |
  bash -s -- v1.2.3
```

Add `--progress` (`... | bash -s -- --progress`) to show a progress bar while
the archive downloads.

The installer asks for the role (arrow keys and Enter) and the binary
directory (default `~/.local/bin`, Tab completes). Then `narsor-cli init`
asks for the Narsor data directory (default `~/.narsor`). The prompts read
from the terminal, so they also work with `curl ... | bash`. Each step
(download, verification, role, binary directory, configuration,
installation, `PATH`) starts with its own `==>` heading, and the last line
names the installed version.

## 2. Choose a role

| Role | Installed programs | Use |
| --- | --- | --- |
| `local` | `narsor`, `narsor-cli`, `narsor-web`, `narsor-server`, `narsor-controller`, `narsor-runner`, `narsor-observer-worker` | Run the TUI, CLI and browser interface with the local server and controller. |
| `frontend` | `narsor`, `narsor-cli`, `narsor-web`, `narsor-controller` | Connect the TUI, CLI or browser interface to a separately operated server. `narsor-controller` checks and builds the runtime images that the frontends publish. |
| `server` | `narsor-server`, `narsor-controller`, `narsor-runner`, `narsor-observer-worker`, `narsor-cli` | Run a network control plane. Automation scripts need `narsor-cli`. Add `--with-frontend` to install the TUI and `narsor-web` too. See [Install a network server](server.md). |
| `admin` | `narsor-admin` | Administer a multi-user Kubernetes platform. Writes no configuration; see [Install on Kubernetes](kubernetes.md). |

### Local tasks: process or Docker

For the `local` role, `narsor-cli init` also asks for the **work mode for
local tasks**:

- `process` (the default): tasks run on the host as your user;
- `docker`: each task runs in a hardened container; needs rootful Docker or
  Podman.

Pass `--local-mode process|docker` to answer without the question. On an
update, the mode of the existing configuration is the default answer; in
non-interactive mode without the option, `init` uses that mode, or
`process` when there is no configuration yet. When you choose `docker`, `init` checks rootful Docker and Podman and writes
`controller.local.mode: docker` and `controller.local.engine`: the engine
that is ready, Docker when both are (the question lets you choose), or the
one `--docker-engine docker|podman` names. See
[Podman](../user/local-docker.md#podman) for what Podman needs. When the catalogue has no runtime file yet,
it also creates the example
[runtime definitions](../user/local-docker.md#the-runtime-definitions) in
`{catalog}/runtime/`: `runtime-runner.yaml` (Debian with `base-tools` and
`claude-code`), `runtime-automation.yaml` (Debian with `base-tools`) and
`components/`. On an update it takes the catalogue from the existing
configuration. Existing runtime files are never changed. If the engine is not ready,
the question asks whether to write the docker mode anyway (default: no, use
`process`); an explicit `--local-mode docker` is written with a warning.
The `server` role refuses `--local-mode docker`.

After the installation, store the Claude Code token, then build and
publish the task image as [Local tasks in Docker](../user/local-docker.md#setup)
describes. Until you publish it, a new task waits in the queue. Automation
scripts wait in the same way for their own image.

## 3. What the installer writes

The installer downloads the archive, verifies its checksum, copies the
binaries and, only after your consent, adds the binary directory to
`~/.bashrc` (the line carries a `# narsor-installer` marker). Then it runs
`narsor-cli init`, which creates or updates only the configuration.

The data directory is the root: the configuration gets `global.root: ROOT`
and the `server` section with the relative directories `catalog`, `state`
and `work` (they resolve to `ROOT/catalog`, `ROOT/state`, `ROOT/work`),
followed by the other settings as commented-out defaults inside their
sections. Remove the `#` to change one; each comment describes the setting
and names its environment variable, for example
`# Env: NARSOR_SERVER__MODE`. See [Configuration](../user/configuration.md)
for the file and [the on-disk layout](../user/configuration.md#the-on-disk-layout)
for what goes where.

**An existing configuration is never overwritten.** The installer writes
`config.yaml.new` next to it with the default values and does not ask for
the data directory (use `--data-dir` to choose another root); compare the
two files and copy over what you need.

**Running Narsor processes.** If Narsor processes of your user are already
running, the installer lists them before it replaces the binaries and asks
whether to stop them. Stopping them interrupts running tasks. A stopped
process gets `SIGTERM` and 10 seconds to exit, then `SIGKILL`. If you answer
no, they keep running the previous version until you restart them.
Non-interactive installation never stops anything unless you pass
`--stop-running`; without it the installer only prints the list.

The installer also removes `narsor-migrate`, a program of older releases,
from the binary directory. It does not convert the data of an older
version: to update an installation older than v0.34.0, see
[Updates](../operations/updates.md#update-that-removes-the-version-migrations).

Every program reports the version of its release: `narsor-cli --version`
prints `narsor-cli 1.2.3` for the release tagged `v1.2.3`. The archive's
`manifest.json` carries the same version, and the installer refuses an
archive whose version does not match the tag it asked for.

## 4. Install the agent harnesses

The installer does not install agent harness CLIs. Install the ones your
workflows use (Claude Code `claude`, `codex`, `opencode`, the GitHub Copilot
CLI `copilot`) on the host or in the task image that runs `narsor-runner`,
and put them on `PATH`. For Copilot, `COPILOT_CLI_PATH` can name the CLI
instead. The GitHub Copilot SDK in `narsor-runner` targets Copilot CLI
1.0.104; see [Running AI agents](../user/agents.md).

## 5. Check the installation

```bash
narsor-cli --version
narsor-cli config show        # the settings in force and where each comes from
```

With the `local` role, go on with the
[quick start in the README](../../README.md#quick-start). With the
`frontend` role, go on with [Connect to a server](../user/connecting.md).

## Unattended installation

For container builds and scripts, give the role and the directories so the
installer never prompts:

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh |
  bash -s -- --role frontend --non-interactive \
    --bin-dir /usr/local/bin \
    --data-dir /var/lib/narsor \
    --config-file /etc/narsor/config.yaml
```

| Option | Meaning |
| --- | --- |
| `--role local\|frontend\|server\|admin` | the role; required with `--non-interactive` |
| `--bin-dir <dir>` | the binary directory; required with `--non-interactive` |
| `--data-dir <dir>` | the data directory (default `~/.narsor`) |
| `--config-file <file>` | the configuration file; default: the effective configuration file, or the user's default path if none exists |
| `--local-mode process\|docker` | the work mode of local tasks (`local` role) |
| `--docker-engine docker\|podman` | the container engine of the `docker` work mode |
| `--with-frontend` | also install the frontend programs (`server` role) |
| `--stop-running` | stop running Narsor processes without asking |
| `--update-bashrc` | add the binary directory to `~/.bashrc`; without it, a non-interactive installation never changes a shell startup file |
| `--progress` | show a progress bar while the archive downloads |

The `server` role has more options; see
[Install a network server](server.md#1-install-the-server-role).

The installer respects effective `NARSOR_*` settings. An environment value
overrides the same file setting; installer options that disagree with the
effective value are rejected. If an effective system-wide configuration is
not writable, the interactive installer asks for another target; a
non-interactive installation must use a writable `--config-file`.

## Verify the build provenance

The installer verifies the archive checksum before it extracts the archive.
The checksum is published next to the archive, so this detects corruption
but does not authenticate the publisher. To verify the GitHub build
provenance yourself, download the archive and the `provenance.jsonl`
release asset, then use a recent GitHub CLI:

```bash
gh attestation verify narsor-linux-x86_64-gnu.tar.gz \
  --bundle provenance.jsonl \
  --repo glakartur/narsor \
  --signer-workflow glakartur/narsor/.github/workflows/release.yml
```

## Uninstall

The same script removes what it installed:

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh |
  bash -s -- --uninstall
```

It deletes only the Narsor binaries from the binary directory
(`~/.local/bin` unless `--bin-dir` is given) and the marked `~/.bashrc` line.
Configuration and data stay in place. Pass the same `--bin-dir`,
`--data-dir`, and `--config-file` values you used to install.

`--purge` also removes the configuration file, its `.bak.*` backups and
generated `.new` file, and the data directory (`--data-dir`, default
`~/.narsor`), with the backups that older versions wrote in its `backups/`.
It first lists what it will delete and asks for confirmation; with
`--non-interactive`, the `--purge` flag is the confirmation. Directories
that the configuration names outside the data directory are listed and
kept, and a data directory that contains your home directory is refused.
`--purge` runs the installed `narsor-cli purge`, so it needs the binaries to
still be present. A controller started by hand keeps its state below its
own `--state-root` (by default `$XDG_STATE_HOME/narsor/narsor-controller-local/`)
and its task storages below `--work-root`; `--purge` does not remove them.

Docker images and containers of the Docker work mode are removed as
[Local tasks in Docker](../user/local-docker.md#cleaning-up) describes.
