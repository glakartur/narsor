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
narsor-cli auth login            # sign in; asks for the claim code when the instance has no owner
narsor                           # the TUI
```

`auth login` reads the server's published login configuration, opens your
browser and stores a refreshable token for that server in
`~/.cache/narsor/login/` (see
[`auth login`](cli.md#auth-login-and-auth-logout) for the options, and
[`--device`](cli.md#auth-login-and-auth-logout) for a browser on another
computer, for example over SSH). `narsor-cli`, `narsor` and `narsor-web` then use the
stored login.

After the sign-in, `auth login` tells you whether you own the instance.
There are two paths:

- **The administrator gave you a claim code.** The instance has no owner
  yet, and `auth login` asks for the code (the text is hidden; Esc skips).
  The first identity that presents the code owns the instance; every other
  identity is refused (`403`). The code changes when the server restarts:
  when it is refused, ask the administrator for the current code. A
  refused code does not undo the sign-in. Try again with
  `narsor-cli auth login --claim-code-stdin` or `narsor-cli auth claim <code>`.
- **The administrator gave you only the URL.** The instance has an owner
  value: a value of a claim in your token. When it is your value,
  `auth login` prints `Owner: yes`, and you need no code.

The TUI and the browser interface ask for the claim code in the same way
when the instance has no owner.

### Your owner value

The administrator can give you the instance by your owner value. It is the
value of one claim of your token at the identity provider of the platform.
By default the claim is `sub`, your subject. Run `narsor-cli auth whoami`
on any instance of the platform:

```console
$ narsor-cli auth whoami
Mode: network
Identity: 2c4e9a71-5b0d-4f7e-9c1a-8d3b6e2f4a10 at https://issuer.example.com
Owner: no
Claimed: yes
Owner claim: email = alice@example.com
```

For `sub`, send the subject of the `Identity:` line. When the platform uses
another claim, send the value of the `Owner claim:` line. That line shows
only on an instance whose owner value names a claim other than `sub`, or
uses `every_request`. When an instance names another owner value,
`auth login` prints the line too, and asks you to send your value to the
administrator. `(not in your token)` means that your access token does not
have the claim: tell the administrator.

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
- [The catalogue](catalogue.md): profiles, task images and secrets.
