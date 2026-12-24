# Install a network server

This guide installs a Narsor control plane in **network mode** on a
dedicated Linux VM, behind an existing corporate HTTPS proxy. The server
starts its own local controller, which runs the tasks on the VM in Docker
containers. The server has one owner, who
connects to it from their own computers with the frontend programs. Every
other identity is refused (`403`).

For one instance per user on a Kubernetes cluster, use
[Install on Kubernetes](kubernetes.md) instead.

```mermaid
flowchart TB
    pc["your computers<br/>narsor · narsor-cli · narsor-web"]
    idp["OIDC identity provider"]
    proxy["corporate HTTPS proxy<br/>terminates TLS"]
    subgraph vm["dedicated VM"]
        srv["narsor-server<br/>mode: network"]
        ctl["narsor-controller local<br/>started by the server"]
        run["narsor-runner<br/>one container per task"]
        obs["narsor-observer-worker<br/>one container (optional)"]
        ctl -- starts --> run
        ctl -- starts --> obs
    end
    pc -- "HTTPS + token" --> proxy -- "HTTP, X-Forwarded-Proto" --> srv
    pc -. "auth login" .-> idp
    srv -. "checks tokens (JWKS)" .-> idp
    ctl -. "loopback listener" .-> srv
    run -. "loopback listener" .-> srv
    obs -. "loopback listener" .-> srv
    class srv focal
    class ctl,run,obs narsor
    class pc,idp,proxy ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

> **Use a dedicated VM.** Tasks run in Docker containers, and the `docker`
> group is root on the host. With `--insecure-process-mode` (below) tasks run
> as the VM's account, without a container: whoever owns the server can then
> run any program and read every file that account can read. Use a minimally
> privileged account and no unrelated credentials.

You need:

- the VM (x86_64 Linux, see [Install on Linux](linux.md));
- an HTTPS proxy that is the only network path to the server. It must
  terminate TLS, set `X-Forwarded-Proto: https`, pass the `Authorization`
  header unchanged, not rewrite the path, query or body, and not buffer the
  event stream (see [Trusted proxy and TLS](../operations/server.md#network-mode));
- an OIDC identity provider: the issuer URL and the audience of the access
  tokens, and optionally a public client for `narsor-cli auth login` (see
  [Login configuration](../operations/oidc-login.md)).

## 1. Install the server role

```bash
curl -fsSL https://github.com/glakartur/narsor/releases/latest/download/install.sh |
  sudo bash -s -- --role server --non-interactive \
    --with-frontend \
    --bin-dir /usr/local/bin \
    --data-dir /var/lib/narsor \
    --config-file /etc/narsor/config.yaml \
    --server-bind 10.20.0.5:8080 \
    --oidc-issuer https://login.example.com/realms/narsor \
    --oidc-audience narsor-api \
    --trusted-proxy 10.20.0.12/32
```

Replace the example addresses and identity settings with the values of the
network and identity operators. The `server` role needs:

* `--server-bind`: an address the proxy can reach, not a loopback address;
* `--oidc-issuer` (HTTPS) and `--oidc-audience`;
* one or more `--trusted-proxy` IP addresses or CIDR ranges of the proxy.

Tasks run in Docker containers (`controller.local.mode: docker`; see
[Local Docker](../user/local-docker.md)). `--insecure-process-mode` runs them
as processes instead: a task then runs as the server's account and can read
the server's state, other tasks and the automation secrets. The installer
then writes `controller.local.mode: process` and the consent
`controller.local.insecure_process_mode: true`.

The role installs `narsor-cli`, which you need on the VM for the owner
commands below. `--with-frontend` adds the TUI and `narsor-web`. The other
options are
in [Install on Linux](linux.md#unattended-installation). Without
`--non-interactive` the installer asks for these values.

The installer configures `server.mode: network`, the `server.oidc` group,
proxy TLS termination and the trusted proxy list (`server.tls`), and
`server.controller: local`: the server starts its own local controller. To let
users sign in with `narsor-cli auth login`, add the client settings of
[the login configuration](../operations/oidc-login.md#2-the-settings).
All network-mode settings are described in
[The control plane](../operations/server.md#network-mode). Network policy
that restricts the server to the corporate network is outside Narsor.

## 2. Start the server

The installer prints the command that starts the server with the selected
configuration file. The server starts its own local controller. The
installer installs no systemd unit: the VM's own service manager starts and
supervises the server.

The server finds `narsor-controller` and `narsor-observer-worker` only next
to itself, never on `PATH`: keep all binaries in one directory.

## 3. Claim the server

Without an owner setting, the server prints a one-time **claim code** at
start and stores it at `{state}/narsor-server/auth/claim-code` (mode
`0600`). The first person who presents it owns the installation. From any
computer with the frontend:

```bash
narsor-cli auth login --server https://narsor.example.com   # asks for the claim code after the sign-in
```

When you own the server at the end, `auth login` saves its URL as
`client.server`, so later commands need no `--server`.

`auth login` needs the client settings of step 1. Without them, use a
token source (see [Tokens](../user/connecting.md#tokens)) and
`narsor-cli auth claim '<claim-code>'`. To give the installation to a known
person without a code, see [The owner](../operations/server.md#the-owner).

## 4. Approve the catalogue

The server has no catalogue yet. It refuses a new task until you approve one,
with the image that the tasks run in. The controller on the VM runs tasks in its own Docker daemon,
so an image that you build on your own computer goes through a registry
that the VM's Docker can pull from. On your computer, with the frontend,
Docker or Podman and a login to that registry, set the registry in the
configuration file:

```yaml
client:
  image:
    registry: registry.example.com/team
```

Then approve your catalogue. In an empty folder the command offers an example
first:

```bash
narsor-cli catalog approve
```

The command is described in [`catalog`](../user/cli.md#catalog), the images in
[The runtime images](../user/task-image.md).

## 5. Optional: run automations

Automations of the catalogue need the observer worker, which is off by
default. Turn it on as [The observer worker](../operations/observer-worker.md)
describes. The scripts run in the image of `runtime-automation`: add that file to
your catalogue and approve it as in step 4. The scripts wait until this image
is approved and every secret of its
components has a value on the VM.

## 6. Connect your other computers

Give each user the server's HTTPS URL. On each computer with the
frontend, the user signs in once with
`narsor-cli auth login --server https://narsor.example.com`, as
[Connect to a server](../user/connecting.md) describes. The sign-in saves
the URL for later commands.
