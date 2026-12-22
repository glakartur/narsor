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

## 4. Publish the task image

The server has no task image yet. A new task waits in the queue until you
publish one. The controller on the VM runs tasks in its own Docker daemon,
so an image that you build on your own computer goes through a registry
that the VM's Docker can pull from. On your computer, with the frontend
(the `frontend` role installs `narsor-controller` too), Docker and a
`docker login` to that registry:

```bash
narsor-cli image build --runtime runner --push registry.example.com/team
```

`client.image.registry` saves the prefix for later builds. The definition,
the check and the proposal are described in
[The runtime images](../user/task-image.md).

## 5. Optional: run the tasks on another computer

By default the server's own controller runs the tasks on the VM. To run
them on another computer (a laptop, a workstation) instead, make that
computer's controller the server's one controller. Read
[An external local controller](../operations/server.md#an-external-local-controller)
first: there tasks run as the computer's user, without a container.

1. Set `server.controller: external` in the server's configuration file and
   restart the server. It now starts no controller of its own, and tasks
   show `controller offline` until the external one holds the lease.
2. Create the enrollment code as the owner:

   ```bash
   NARSOR_SERVER='https://narsor.example.com' \
     narsor-cli controller enroll-code
   ```

3. On the computer, set `controller.local.catalog` in its Narsor
   configuration file to a catalogue directory with `profiles/`, and store
   each secret that the profiles and the task image declare with
   `narsor-controller local secret set <name> --runtime runner` (the value comes from
   standard input; `--state-root` as for the controller below). The
   controller assembles each task's environment from these and from the
   task image that the owner published.
4. With `narsor-controller` and `narsor-runner` in one directory, start the
   controller. The code goes in the environment or in a file, never on the
   command line:

   ```bash
   NARSOR_ENROLLMENT_CODE=<code> narsor-controller local \
     --control-plane https://narsor.example.com \
     --work-root ~/narsor-work
   ```

The controller connects outbound to the HTTPS endpoint. It keeps its task
storages in `<work root>/narsor-controller-local/` (`--work-root`,
required) and its credential (`0600`) and records in
`<state root>/narsor-controller-local/` (`--state-root`, by default
`$XDG_STATE_HOME/narsor`). The former `--storage` and `--credential-file`
are refused with the flag that replaces them. At start the controller
prints the server's address and a warning. Check that it holds the lease:

```bash
narsor-cli controller list
```

By default a task waits until you approve, on that computer, each
repository address it clones (`narsor-cli repository-address approve
'<address>'`). See
[Repository addresses](../operations/server.md#repository-addresses).

## 6. Optional: run automations

Automations of the catalogue need the observer worker, which is off by
default. Turn it on as [The observer worker](../operations/observer-worker.md)
describes. Then build and publish the image of their scripts, on your computer
as in step 4:

```bash
narsor-cli image build --runtime automation --push registry.example.com/team
```

The scripts wait until this image is published and every secret of its
components has a value on the VM.

## 7. Connect your other computers

Give each user the server's HTTPS URL. On each computer with the
frontend, the user signs in once with
`narsor-cli auth login --server https://narsor.example.com`, as
[Connect to a server](../user/connecting.md) describes. The sign-in saves
the URL for later commands.
