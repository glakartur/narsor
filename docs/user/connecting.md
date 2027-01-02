# Connect to a server

Without a server address, `narsor`, `narsor-cli` and `narsor-web` use the
local daemon of your computer, and start it when it does not run. This page is
for a server elsewhere: an instance on a Kubernetes platform, or a network
server. You need the frontend programs (see
[Install on Linux](../install/linux.md), role `frontend`) and the server's
URL.

## Sign in and claim

```bash
# sign in; asks for the claim code when the instance has no owner
narsor-cli auth login --server https://<user>.narsor.example.com   # or https://narsor.example.com/u/<user>
narsor                           # the TUI, on the saved server
```

`narsor` needs no earlier `auth login`: without a login it opens and shows
its [sign-in window](tui.md#sign-in).

When you own the instance at the end, `auth login` saves the URL as
`client.server` (see [Save the server](#save-the-server)). Later commands
need no address.

`auth login` reads the server's published login configuration, opens your
browser and stores a refreshable token for that server in
`~/.cache/narsor/login/` (see
[`auth login`](cli.md#auth-login-and-auth-logout) for the options, and
[`--device`](cli.md#auth-login-and-auth-logout) for a browser on another
computer, for example over SSH). `narsor-cli`, `narsor` and `narsor-web` then use the
stored login.

After the sign-in, `auth login` makes sure that you own the instance:

```mermaid
flowchart LR
    login["narsor-cli auth login"] --> q{"the instance"}
    q -- "is yours<br/>(your owner value, or claimed before)" --> yes(["Owner: yes"])
    q -- "has no owner" --> code["enter the claim code<br/>of the administrator"] --> yes
    q -- "is someone else's" --> no(["Owner: no<br/>and the reason"])
    class yes focal
    class login,code narsor
    class no ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| `auth login` prints | What to do |
| --- | --- |
| `Owner: yes` | Nothing: you own the instance. |
| `This instance has no owner yet. …` | Type the claim code of the administrator (hidden; 3 attempts; Esc skips). Without a terminal: `printf '%s\n' "$CODE" \| narsor-cli auth login --claim-code-stdin`. |
| `The claim failed: …` (exit code 1) | The code is wrong or old: it changes when the server restarts. Ask for the current code and run `auth login` again. You stay signed in. |
| `This instance is assigned to another identity.` | The instance has an owner value that is not yours. Send the `Owner claim:` line of the output to the administrator. |
| `This instance is owned by another identity.` | Someone else owns the instance. Send your `Identity:` line of `narsor-cli auth whoami` to the administrator. |

`narsor-web` does the same before it opens: it asks for the claim code, or
shows the reason and does not open. The TUI opens first and asks inside its
screen: see [Sign in](tui.md#sign-in).

### Your owner value

The administrator can give you an instance by your owner value: the value
of one claim of your token, by default `sub`. `narsor-cli auth whoami` on
any instance of the platform shows it:

```console
$ narsor-cli auth whoami
Mode: network
Identity: 2c4e9a71-5b0d-4f7e-9c1a-8d3b6e2f4a10 at https://issuer.example.com
Owner: no
Claimed: yes
Owner claim: email = alice@example.com
```

- Claim `sub`: send the subject of the `Identity:` line.
- Another claim: send the value of the `Owner claim:` line. The line shows
  only on an instance that uses that claim.
- `(not in your token)`: your access token does not have the claim. Tell
  the administrator.

## Save the server

`narsor` and `narsor-cli` use the first server they find:

| Order | Source | Example |
| --- | --- | --- |
| 1 | `--server <URL>` | `narsor-cli --server https://a.example.com task list` |
| 2 | `NARSOR_SERVER` | `export NARSOR_SERVER=https://a.example.com` |
| 3 | the `client.server` setting (`NARSOR_CLIENT__SERVER` or the configuration file) | `client:`<br>`  server: "https://a.example.com"` |
| 4 | none of them | the local daemon |

`narsor-web` has no `--server` and does not read `NARSOR_SERVER`. It uses
`web.upstream` when that is set, else `client.server`, else the local
daemon (see [Configuration](configuration.md)).

The URL must be `https://` (plain `http://` only for a loopback host).

`narsor-cli auth login --server <URL>` saves the URL as `client.server` in
the configuration file only when all of these are true:

- the URL came from `--server`, not from `NARSOR_SERVER`;
- you own the instance at the end of the command (`Owner: yes`);
- the configuration in force has no `client.server` yet.

| Configuration in force | What `auth login` does |
| --- | --- |
| no file | creates `$XDG_CONFIG_HOME/narsor/config.yaml` (default `~/.config/narsor/config.yaml`) with only `client.server` |
| your user file, or the file of `--config` | adds `client.server`; every other line and comment stays |
| only `/etc/narsor/config.yaml` | saves nothing (a user file would hide every system setting) and prints the lines to add |
| `client.server` names another server | changes nothing and prints the saved server |

You stay signed in when the address is not saved. `auth logout` does not
change `client.server`. To change or remove a saved server, edit the
configuration file.

## Tokens

The CLI and the TUI never take a token on the command line. They read the
first of:

1. `--token-file` / `NARSOR_TOKEN_FILE`: a file that your token helper
   keeps fresh;
2. `--token-command` / `NARSOR_TOKEN_COMMAND`: a command that prints a
   token, for example `oidc-token narsor`;
3. `NARSOR_TOKEN`: a fixed token;
4. the login that `narsor-cli auth login` stored.

Use a token source when the server publishes no login configuration. After
a `401` the file or command is read again and the request is sent once more;
a `403` (not the owner, or not through the proxy) is never retried. For the
browser interface, see [Tokens](web.md#tokens).

## A sleeping instance

On a multi-user Kubernetes platform, an instance with nothing to do sleeps
after about 15 minutes without a client. An open TUI or web page keeps it
awake. The first request after that wakes it for you — only your own
sign-in does — and takes up to about a minute: `narsor-cli` prints
`Waking the instance…` and goes on by itself, and the TUI and the web
interface show `◌ Waking the instance… (5s)` and retry. Instances with a
timer (a usage-limit resume, an automation) wake by themselves shortly
before it. The rules are in
[The gateway and sleeping instances](../operations/gateway.md#when-an-instance-sleeps).

## Next steps

- [The first approval](../install/README.md#the-first-approval): a new
  instance runs no task until you approve a [catalogue](catalogue.md).
- [Tasks](tasks.md): what happens to a task on a server.
- [Your instance on Kubernetes](kubernetes.md): what you configure in your
  own namespace.
- [The catalogue](catalogue.md): profiles, runtimes and secrets.
