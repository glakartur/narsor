# Connect to a server

Without `--server`, `narsor`, `narsor-cli` and `narsor-web` use the local
daemon of your computer, and start it when it does not run. This page is
for a server elsewhere: an instance on a Kubernetes platform, or a network
server. You need the frontend programs (see
[Install on Linux](../install/linux.md), role `frontend`) and the server's
URL.

## Sign in and claim

```bash
export NARSOR_SERVER=https://<user>.narsor.example.com   # or https://narsor.example.com/u/<user>
narsor-cli auth login            # sign in with the company identity provider
narsor-cli auth claim <code>     # once, for an instance without an owner
narsor                           # the TUI
```

`auth login` reads the server's published login configuration, opens your
browser and stores a refreshable token for that server in
`~/.cache/narsor/login/` (see
[`auth login`](cli.md#auth-login-and-auth-logout) for the options, and
[the device code flow](cli.md#auth-login-and-auth-logout) for an SSH session
without a display). `narsor-cli`, `narsor` and `narsor-web` then use the
stored login.

`auth claim` makes you the owner of an instance with the one-time code you
got from the administrator (or from the server's log). The first identity
that presents the code owns the instance; every other identity is refused
(`403`). `narsor-cli auth whoami` shows who you are to the server.

`--server <URL>` on the command line wins over `NARSOR_SERVER`. The URL
must be `https://` (plain `http://` only for a loopback host).

## A connection profile instead of a variable

The operator of a server can give you a connection profile, a file with
only the server's HTTPS URL. Import it once:

```bash
narsor-cli connection-profile import narsor-connection.yaml
```

The interactive import prints the endpoint and asks whether to trust its
HTTPS origin; add `--trust-server` to accept it without the question. The
endpoint is saved to `$XDG_CONFIG_HOME/narsor/connection.yaml` (default
`~/.config/narsor/connection.yaml`). The file contains no token.
`--server` and `NARSOR_SERVER` take precedence over the imported profile.
If none is set, the local daemon is used.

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

- [Tasks](tasks.md): what happens to a task on a server.
- [Your instance on Kubernetes](kubernetes.md): what you configure in your
  own namespace.
- [The catalogue](catalogue.md): backends, profiles, task images and
  secrets.
