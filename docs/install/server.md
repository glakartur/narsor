# Install a network server

This guide installs a Narsor control plane in **network mode** on a
dedicated Linux VM, behind an existing corporate HTTPS proxy, with the VM
itself as the backend that runs the tasks. The server has one owner, who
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
        ctl["narsor-controller local<br/>backend workstation"]
        run["narsor-runner<br/>one process per task,<br/>as the VM's account"]
        obs["narsor-observer-worker<br/>(optional)"]
        srv -- starts --> obs
        ctl -- starts --> run
    end
    pc -- "HTTPS + token" --> proxy -- "HTTP, X-Forwarded-Proto" --> srv
    pc -. "auth login" .-> idp
    srv -. "checks tokens (JWKS)" .-> idp
    ctl -. "outbound HTTPS" .-> proxy
    run -. "outbound HTTPS" .-> proxy
    class srv focal
    class ctl,run,obs narsor
    class pc,idp,proxy ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

> **Tasks run as the VM's account, without a container.** Whoever owns the
> server can ask the controller to run any program and read every file that
> account can read. Use a dedicated VM with a minimally privileged account
> and no unrelated credentials.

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

`--with-frontend` also installs `narsor-cli`, which you need on the VM for
the owner commands below and for automation scripts. The other options are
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

If `server.owner_subject` is not set, the server prints a one-time **claim
code** at its first start and stores it at
`{state}/narsor-server/auth/claim-code` (mode `0600`). The first person who
presents a valid token with the code owns the installation. From any
computer with the frontend:

```bash
export NARSOR_SERVER=https://narsor.example.com
narsor-cli auth login
narsor-cli auth claim '<claim-code>'
narsor-cli auth whoami
```

`auth login` needs the client settings of step 1. Without them, use a
token source instead (see [Tokens](../user/connecting.md#tokens)).

## 4. Connect a workstation controller

Create the enrollment code as the owner:

```bash
NARSOR_SERVER='https://narsor.example.com' \
  narsor-cli controller enroll-code
```

On the VM, with `narsor-controller` and `narsor-runner` in one directory,
start the controller. The code goes in the environment or in a file, never
on the command line:

```bash
NARSOR_ENROLLMENT_CODE=<code> narsor-controller local \
  --control-plane https://narsor.example.com \
  --work-root /var/lib/narsor/work
```

The controller connects outbound to the HTTPS endpoint. It keeps its task
storages in `<work root>/narsor-controller-local/` (`--work-root`,
required) and its credential (`0600`) and records in
`<state root>/narsor-controller-local/` (`--state-root`, by default
`$XDG_STATE_HOME/narsor`). The former `--storage` and `--credential-file`
are refused with the flag that replaces them. At start the controller
prints the server's address, the backend it serves and a warning. Check
that it holds the lease:

```bash
narsor-cli controller list
```

The same steps connect any other computer (a laptop, another workstation)
as a backend. Register it under its own id first:

```yaml
# {catalog}/backends/laptop.yaml
kind: local
limits:
  max_concurrent_tasks: 1
  default_resources: { cpu_millicores: 1000, memory_mib: 2048 }
```

A network server refuses `backends/local.yaml` at start: that id belongs to
a trusted daemon. What such a controller allows and refuses is in
[A computer as a backend](../operations/server.md#a-computer-as-a-backend).

## 5. Optional: run automations

Automations of the catalogue need the observer worker, which is off by
default. Turn it on as [The observer worker](../operations/observer-worker.md)
describes.

## 6. Connect your other computers

Export a profile that contains only the server's HTTPS URL, and copy the
file to each computer where you use the frontend:

```bash
narsor-cli connection-profile export \
  --server https://narsor.example.com \
  --output narsor-connection.yaml
```

Import it there and sign in as [Connect to a server](../user/connecting.md)
describes.
