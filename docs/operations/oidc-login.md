# Login configuration for `narsor-cli auth login`

This guide is for the administrator of a network-mode Narsor server. It
tells you how to register one OIDC client at your identity provider and how
to configure the server so that a user needs only the instance URL:

```bash
narsor-cli auth login --server https://narsor.example.com/u/ann   # asks for the claim code when the instance has no owner
narsor                            # the TUI, on the saved server
```

Sections 1 to 3 describe a **public client**: the CLI signs in at the
provider itself. When your provider offers only confidential clients (clients
with a secret), use [the login through the gateway](#4-login-through-the-gateway-confidential-client).

The server settings are in [the configuration reference](../user/configuration.md)
and the network-mode setup is in [The control plane](server.md#network-mode).

## 1. What the CLI does

```mermaid
sequenceDiagram
    participant U as narsor-cli auth login
    participant S as Narsor server
    participant I as identity provider
    participant B as browser
    U->>S: GET /auth/v1/client-config (public)
    S-->>U: issuer, client id, scopes, redirect URI
    U->>I: GET /.well-known/openid-configuration
    U->>B: open the authorization URL (PKCE)
    B->>I: the user signs in
    I-->>U: redirect to http://127.0.0.1/callback with a code
    U->>I: exchange the code for tokens
    U->>U: store the tokens in ~/.cache/narsor/login/ (0600)
    U->>S: auth whoami with the access token
    S->>I: verify the token (JWKS)
    S-->>U: Signed in as <subject>
```

1. It reads `GET <server>/auth/v1/client-config`. This route is public (no
   token). It gives the issuer, the client id, the scopes, the extra
   authorization parameters and, optionally, the redirect URI.
2. It reads the issuer's discovery document
   (`<issuer>/.well-known/openid-configuration`). The `issuer` in the
   document must be equal to the configured issuer, character for
   character.
3. It signs the user in with one of two flows:
   - **Authorization code with PKCE** (`S256`), with a redirect to a
     listener on the user's own computer (`http://127.0.0.1/callback` by
     default, on a random port). The CLI prints the URL and tries to open
     a browser.
   - **Device code** (RFC 8628), only when the discovery document lists a
     `device_authorization_endpoint`. The CLI uses it when the user gives
     `--device`, or on an SSH session without a display.
4. It stores the tokens in `~/.cache/narsor/login/<hash>.json`
   (`$XDG_CACHE_HOME` when it is set), mode `0600`, in a directory of mode
   `0700`. There is one file for each server URL, so two instances behind
   two path prefixes of one host have two logins.
5. It sends the **access token** to the server (never the ID token) and
   calls `auth whoami` to make sure that the server accepts it.

`narsor-cli`, the TUI `narsor` and `narsor-web` (with `web.token: server`)
then use the stored login. They refresh the access token with the refresh
token shortly before it expires. When several processes find an expired
token at the same time, only one of them refreshes it (a file lock), so a
provider that rotates refresh tokens does not revoke the login.

**Token sources, in order.** `--token-file` / `NARSOR_TOKEN_FILE`, then
`--token-command` / `NARSOR_TOKEN_COMMAND`, then `NARSOR_TOKEN`, then the
login store. A configured source always wins over the login store.

**Register one public client.** All instances of the platform share one
client registration. It is a public client: the CLI has no client secret. `narsor-cli auth logout` revokes the refresh token (when the
provider has a revocation endpoint) and deletes the file.

## 2. The settings

| Setting | Environment variable | Meaning |
|---|---|---|
| `server.oidc.client_id` | `NARSOR_SERVER__OIDC__CLIENT_ID` | The public client id. Empty: the server publishes no login configuration (`404`). |
| `server.oidc.client_scopes` | `NARSOR_SERVER__OIDC__CLIENT_SCOPES` | The scopes. Empty: `openid offline_access`. |
| `server.oidc.client_extra_params` | `NARSOR_SERVER__OIDC__CLIENT_EXTRA_PARAMS` | Extra authorization parameters, `key=value`. |
| `server.oidc.client_redirect_uri` | `NARSOR_SERVER__OIDC__CLIENT_REDIRECT_URI` | The loopback redirect URI. Empty: `http://127.0.0.1/callback` on a random port. |

```yaml
server:
  mode: network
  oidc:
    issuer: https://login.example.com/realms/narsor
    audience: narsor-api
    client_id: narsor-cli
    client_scopes: [openid, offline_access]
    client_extra_params: []
    client_redirect_uri: "http://127.0.0.1:8400/callback"
```

Rules:

- The four settings are network-mode settings. The server refuses them in
  trusted mode, and it refuses scopes, extra parameters or a redirect URI
  without a client id.
- A scope has no space, quote, backslash or control character. Write each
  scope as one list item.
- An extra parameter key has only letters, digits, `_`, `.` and `-`. The
  keys `client_id`, `redirect_uri`, `response_type`, `scope`, `state`,
  `code_challenge` and `code_challenge_method` are refused: the login sets
  them itself. In the environment variable the list is comma-separated, so
  a value cannot contain a comma.
- The redirect URI is `http://` on `127.0.0.1`, `localhost` or `[::1]`, with
  a path and without a query or a fragment. A missing port or port `0`
  means a random port. Use a fixed port when your provider compares the
  port of the redirect URI exactly.
- Prefer `127.0.0.1` where your provider allows it. For `localhost` the CLI
  listens on both `127.0.0.1` and `[::1]`, and the login fails when another
  program holds the port on `[::1]` (it would receive the callback).

A user can replace each value for one login: `--issuer`, `--client-id`,
`--scope` (repeatable; replaces the list), `--extra-param KEY=VALUE`
(repeatable; merged by key), `--redirect-uri`.

The `narsor-instance` Helm chart has the values `oidc.clientId`,
`oidc.clientScopes`, `oidc.clientExtraParams` (a map) and
`oidc.clientRedirectUri`. `narsor-admin` writes them from the `oidc` block
of `~/.config/narsor/admin.yaml` (`client_id`, `client_scopes`,
`client_extra_params`, `client_redirect_uri`).

## 3. Examples

The providers differ only in the values of the settings. The steps below
are a starting point: **check them against your provider version.**

### Entra ID

1. Register an application with the platform "Mobile and desktop
   applications" (a public client). Entra ID ignores the port of a loopback
   redirect URI, so the random port works. Microsoft recommends
   `127.0.0.1` over `localhost`
   ([Redirect URI restrictions](https://learn.microsoft.com/entra/identity-platform/reply-url#prefer-127001-over-localhost)).
   The "Redirect URIs" box of the portal refuses an `http://127.0.0.1` URI,
   so add `http://127.0.0.1/callback` in the application manifest: in
   `publicClient.redirectUris`, or in `replyUrlsWithType` with the type
   `InstalledClient`. Entra ID does not support `[::1]`. If you can use only
   the portal, add `http://localhost/callback` on the platform and use it as
   `client_redirect_uri`.
2. Set "Allow public client flows" to yes if you want the device code flow.
3. In "Expose an API", set the application ID URI `api://<app-id>` and add a
   scope, for example `narsor`.
4. In the manifest of the application that exposes the API, set
   `requestedAccessTokenVersion` to `2` (in older manifests:
   `accessTokenAcceptedVersion`). **This is necessary.** With the default
   (`null`, version 1) Entra ID issues version 1 access tokens. Their `iss`
   is `https://sts.windows.net/<tenant-id>/`, and the server rejects every
   token against the version 2.0 issuer below. With version 2 the `aud` of
   the token is the application id (a GUID), not `api://<app-id>`.
5. To limit who can sign in, set "Assignment required" on the enterprise
   application and assign a group.

```yaml
server:
  oidc:
    issuer: https://login.microsoftonline.com/<tenant-id>/v2.0
    audience: <app-id>           # the GUID: version 2 tokens carry it in aud
    client_id: <app-id>
    client_scopes: [openid, offline_access, "api://<app-id>/narsor"]
    client_redirect_uri: http://127.0.0.1/callback   # http://localhost/callback if you use only the portal
```

The setting that differs: **`client_scopes`** must contain a scope of the
exposed API. Without it Entra ID issues an access token for Microsoft
Graph, and the server rejects it. On the Entra ID side,
`requestedAccessTokenVersion: 2` is necessary (step 4).

### Auth0

1. Create a "Native" application. Add the callback URL
   `http://127.0.0.1:8400/callback`.
2. In the advanced settings, enable the grant "Refresh Token" and, if you
   want it, "Device Code". Enable refresh token rotation.
3. Create an API with the identifier `https://narsor.example.com`. In its
   settings, turn on "Allow Offline Access"; without it Auth0 issues no
   refresh token, and the login expires with the access token.

```yaml
server:
  oidc:
    issuer: https://<tenant>.eu.auth0.com/     # with the trailing /, as discovery shows it
    audience: https://narsor.example.com
    client_id: <client-id>
    client_extra_params: ["audience=https://narsor.example.com"]
    client_redirect_uri: http://127.0.0.1:8400/callback
```

The setting that differs: **`client_extra_params`** must contain the
`audience` of the API. Without it Auth0 issues an opaque access token that
the server cannot verify.

### CAS

For a public client. For a confidential client, see
[the CAS service definition](#cas-as-a-confidential-client).

1. Add an OIDC service definition for a public client: no client secret,
   PKCE required, `serviceId` that matches `http://127.0.0.1:8400/callback`.
2. Set `supportedGrantTypes` to `authorization_code` and `refresh_token`,
   and set `generateRefreshToken: true`; without it CAS issues no refresh
   token, and the login expires with the access token.
3. Enable JWT access tokens (`jwtAccessToken: true`) and set the audience
   that the server expects.

```yaml
server:
  oidc:
    issuer: https://cas.example.com/cas/oidc
    audience: narsor-api
    client_id: narsor-cli
    client_scopes: [openid, offline_access]
    client_redirect_uri: http://127.0.0.1:8400/callback
```

The setting that differs: none on the Narsor side. On the CAS side the
access tokens must be **JWTs** with the right audience; an opaque access
token is rejected.

### Keycloak

1. Create a client with "Client authentication" off (a public client) and
   "Standard flow" on. Set "Proof Key for Code Exchange Code Challenge
   Method" to `S256`. Turn on "OAuth 2.0 Device Authorization Grant" if you
   want it.
2. Add the valid redirect URI `http://127.0.0.1:8400/callback`.
3. Add an audience mapper (or a client scope with one) that adds
   `narsor-api` to the access token.

```yaml
server:
  oidc:
    issuer: https://keycloak.example.com/realms/<realm>
    audience: narsor-api
    client_id: narsor-cli
    client_redirect_uri: http://127.0.0.1:8400/callback
```

The setting that differs: none on the Narsor side. On the Keycloak side
the **audience mapper** is necessary; without it the access token does not
contain `narsor-api`.

### Check the configuration

For each provider:

```bash
narsor-cli --server https://narsor.example.com/u/ann auth login
narsor-cli --server https://narsor.example.com/u/ann auth whoami
```

`auth login` prints `Signed in as <subject> at <issuer>.` when the server
accepts the token.

## 4. Login through the gateway (confidential client)

On a platform with `narsor-gateway`, the gateway can be the OIDC client. It
keeps the client secret and runs the login on a host of its own. A user gives
only the instance URL, as with a public client.

```mermaid
sequenceDiagram
    participant C as narsor-cli
    participant B as browser
    participant G as gateway (login host)
    participant I as identity provider
    C->>G: start a login (PKCE challenge)
    G-->>C: login URL
    B->>G: open the login URL
    G-->>B: redirect to the provider (state, nonce, PKCE)
    B->>I: the user signs in
    I-->>B: redirect to https://<login host>/callback
    B->>G: callback
    G->>I: exchange the code with the client secret
    alt a browser on the same computer
        G-->>B: redirect to 127.0.0.1 with a one-time code
        B->>C: one-time code
    else no local browser
        G-->>B: page with a one-time code
        B-->>C: the user types the code
    end
    C->>G: one-time code and PKCE verifier
    G-->>C: tokens
```

The gateway stores no user token. The CLI keeps the tokens in its login store
and refreshes and revokes them through the gateway.

### Set it up

1. **Update `narsor-cli`, `narsor` and `narsor-web` of every user first.** An
   earlier CLI does not know this login. It tries the login of a public client,
   and the provider refuses it.
2. Select a login host that no instance uses, for example
   `auth.narsor.example.com`. In host mode it can be below the base domain: the
   wildcard DNS record and the wildcard certificate then cover it. In path mode
   it needs a DNS record and a certificate of its own. Users' browsers and
   computers must reach it over HTTPS.
3. Register a confidential client at the provider:
   - redirect URI: `https://auth.narsor.example.com/callback`, exactly;
   - client authentication: `client_secret_basic`;
   - grants: authorization code and, if you want the login to last longer than
     the access token, refresh token;
   - PKCE `S256`, when the provider has a setting for it;
   - JWT access tokens with the audience of your instances.

   Use only letters, digits, `.`, `_` and `-` in the client id and the secret.
   Providers do not all decode other characters in the same way.
4. Put the client secret in a Secret in the gateway's namespace. Read it from a
   file, so that it does not go into the shell history:

   ```bash
   kubectl -n narsor-system create secret generic narsor-login-client \
     --from-file=client-secret=./client-secret.txt
   ```
5. Set the values of the gateway chart:

   ```yaml
   oidc:
     issuer: https://cas.example.com/cas/oidc
     audience: narsor-api
     clientId: narsor-gateway
     # clientScopes: [openid]    the default; must contain openid
   login:
     host: auth.narsor.example.com
     clientSecret: {name: narsor-login-client, key: client-secret}
     # tls: {secretName: …}      when the certificate of the Ingress does not cover the host
   ```

The gateway then answers `GET /auth/v1/client-config` for every instance. The
`oidc.client*` values of the instances are not used for this login.

The gateway does not ask for `offline_access` unless `oidc.clientScopes` names
it. Some providers need it for a refresh token; others refuse it. Without a
refresh token the login works until the access token expires.

### CAS as a confidential client

A starting point for the service definition. **Check it against your CAS
version.**

- `clientId` and `clientSecret` as above, and
  `serviceId: "^https://auth\\.narsor\\.example\\.com/callback$"`.
- `supportedGrantTypes`: `authorization_code` and `refresh_token`;
  `supportedResponseTypes`: `code`.
- `generateRefreshToken: true`. It is `false` by default, and CAS then issues no
  refresh token.
- `jwtAccessToken: true`, with the audience that the instances expect.
- The scope `openid`. Without it CAS sends no ID token, and the gateway refuses
  the login.
- The response mode must be `query` (the default).

### Security

- The login gives the result to the person who signs in: to a loopback address
  on their computer, or as a code on their screen. A login URL that somebody else
  sent gives the sender nothing.
- **One risk stays.** A user who signs in with somebody else's link and then
  sends them the code gives them the login. The page and the terminal warn about
  this. Tell your users: enter the code only in your own terminal.
- A typed code has 8 letters, works once and for 5 minutes. The fifth wrong code
  ends the login.
- A stolen refresh token can be used through the gateway without the client
  secret. Protect `~/.cache/narsor/login/`.
- Everyone who reaches the login host can start a login. The gateway limits the
  logins in progress and the calls to the provider. Also set a request limit for
  the login host at your ingress controller.
- The access log of the ingress controller can contain the query of `/callback`.
  The provider's code in it works once and only with the client secret.
- **Do not give the name of a former login host to an instance.** Old logins in
  the stores of users still send their refresh tokens to that address.

## 5. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `Signed in, but <server> rejects the token` | The access token does not have the audience `server.oidc.audience`. Add the API scope (Entra ID), the `audience` extra parameter (Auth0), JWT access tokens (CAS) or an audience mapper (Keycloak). |
| The server rejects every token, and the audience is right | The `iss` of the access token is not `server.oidc.issuer` (Entra ID version 1 tokens have `https://sts.windows.net/<tenant-id>/`; set `requestedAccessTokenVersion: 2`). To see the claims of a JWT access token, decode its middle part: `jq -r .tokens.access_token ~/.cache/narsor/login/<hash>.json \| cut -d. -f2 \| tr '_-' '/+' \| base64 -d 2>/dev/null; echo`. Do not paste tokens into web sites. |
| The browser cannot reach the redirect (SSH session) | Use `narsor-cli auth login --device` when the provider offers the device code flow. Otherwise set a fixed port in the redirect URI and forward it: `ssh -L 8400:127.0.0.1:8400 <host>`, or open the printed URL on the remote computer. |
| `invalid_grant` on refresh, "the login … has expired or was revoked" | The refresh token expired, was revoked, or was used twice with refresh token rotation. Run `narsor-cli auth login` again, or press `L` in the TUI. |
| Tokens are rejected right after login, or `exp`/`nbf` errors | The clock of the server or of the user's computer is wrong. The server allows 30 s of skew; synchronize the clocks (NTP). |
| `auth login` says the instance publishes no login configuration | `server.oidc.client_id` is not set. Set it, or pass `--issuer` and `--client-id`. |
| The login through the gateway fails with "the gateway cannot use the identity provider" | See the gateway log: `kubectl -n narsor-system logs deploy/narsor-gateway \| grep login:`. It names a missing or refused client secret, an unreachable provider or an unusable ID token. It never contains the secret. |
| The provider refuses the redirect URI of an `auth login` on a platform with a login host | The CLI is older than the login through the gateway. Update it. |
| `The gateway did not sign you in: login_host_conflict` | An instance has the name of the login host. `narsor-admin instance list` names it. Select another login host, or remove the instance. |
| The browser shows a connection error for `127.0.0.1` after the sign-in | The browser is on another computer than the CLI. Use `narsor-cli auth login --device`. |
| The discovery document names another issuer | The configured issuer must be equal to the `issuer` of the discovery document, including a trailing `/`. |
